//! Live Rust engine for `src/agg/join/grace.h` (part 1: hash table, build, probe, eviction,
//! and lifecycle). Partitioned spill/chunking/next-step state machine lives in `join_grace_spill.rs`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_ht::hash::hash_bytes;

use crate::agg_core::exec::{sift_host_alloc_huge, sift_host_realloc_huge};
use crate::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_interrupt_pending};

use crate::agg::plan::spill::host::{
    SIFT_SPILL_MAX_PARTS, SIFT_SPILL_MIN_PARTS, next_pow2_u64, set_err, sift_agg2_gj_bits_close,
    sift_agg2_gj_bits_set, sift_agg2_spill_create, sift_agg2_spill_drop, sift_agg2_spill_free,
    sift_agg2_spill_get, sift_agg2_spill_put, sift_spill_nparts_of, spill_part_of,
};

pub(crate) const SIFT_GJOIN_MAX_LEVEL: u32 = 4;
pub(crate) const GJ_NO_PART: u32 = u32::MAX;
const GJ_MIN_BUDGET: u64 = 32 * 1024;
const GJ_MAX_CHUNK: u64 = 64 * 1024;
const GJ_MIN_CHUNK: u64 = 1024;
const GJ_ROW_OVERHEAD: u64 = 40;
use crate::agg::plan::consts::MAX_ALLOC_SIZE;

pub(crate) const SGJ_INNER: u32 = 0;
pub(crate) const SGJ_LEFT: u32 = 1;
pub(crate) const SGJ_SEMI: u32 = 2;
pub(crate) const SGJ_ANTI: u32 = 3;
pub(crate) const SGJ_RIGHT: u32 = 4;
pub(crate) const SGJ_FULL: u32 = 5;

/// Action codes returned by step functions to `plan_agg2_spill_shells.c`.
pub const GJ_ACT_NONE: c_int = 0;
pub const GJ_ACT_EMIT: c_int = 1;
pub const GJ_ACT_EVAL_MATCH: c_int = 2;
pub const GJ_ACT_ERR: c_int = -1;

/// C-ABI mirror of `SiftGraceStats` (`src/agg/join/grace.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftGraceStats {
    pub build_rows: u64,
    pub probe_rows: u64,
    pub spilled_bytes: u64,
    pub partitions: u32,
    pub max_level: u32,
    pub chunk_passes: u32,
    pub peak_bytes: u64,
}

/// C-ABI mirror of `SiftJoinPair` (`src/agg/join/grace.h`).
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
        Self {
            probe: ptr::null(),
            plen: 0,
            build: ptr::null(),
            blen: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct GjRow {
    pub(crate) hash: u64,
    pub(crate) data: *const u8,
    pub(crate) next: u32,
    pub(crate) klen: u32,
    pub(crate) plen: u32,
    pub(crate) matched: u32,
}

#[repr(C)]
pub(crate) struct GjChunkHdr {
    pub(crate) next: *mut GjChunkHdr,
    pub(crate) size: u32,
    pub(crate) used: u32,
}

pub(crate) struct GjTab {
    pub(crate) rows: *mut GjRow,
    pub(crate) nrows: u32,
    pub(crate) rcap: u32,
    pub(crate) head: *mut u32,
    pub(crate) hcap: u32,
    pub(crate) chunks: *mut GjChunkHdr,
    pub(crate) arena_bytes: u64,
    pub(crate) chunk_size: u32,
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

#[derive(Copy, Clone, Default)]
pub(crate) struct GjRecHdr {
    pub(crate) klen: u32,
    pub(crate) plen: u32,
}

pub(crate) struct GjScan {
    pub(crate) buf: *mut u8,
    pub(crate) cap: u32,
}

impl Default for GjScan {
    fn default() -> Self {
        Self {
            buf: ptr::null_mut(),
            cap: 0,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) enum GjStep {
    Parts,
    Probe,
    BuildTail,
    BuildOnly,
    ChunkLoad,
    ChunkProbe,
    ChunkBuildTail,
    Tail,
}

pub(crate) struct GjFrame {
    pub(crate) level: u32,
    pub(crate) bset: *mut c_void,
    pub(crate) pset: *mut c_void,
    pub(crate) nparts: u32,
    pub(crate) next_part: u32,
    pub(crate) part: u32,
    pub(crate) step: GjStep,
    pub(crate) t: GjTab,
    pub(crate) bsc: GjScan,
    pub(crate) psc: GjScan,
    pub(crate) bits: *mut c_void,
    pub(crate) ord: u64,
    pub(crate) bord: u32,
    pub(crate) bhash: u64,
    pub(crate) bh: GjRecHdr,
    pub(crate) bkey: *const u8,
    pub(crate) bpay: *const u8,
    pub(crate) pending: bool,
    pub(crate) beof: bool,
}

impl Default for GjFrame {
    fn default() -> Self {
        Self {
            level: 0,
            bset: ptr::null_mut(),
            pset: ptr::null_mut(),
            nparts: 0,
            next_part: 0,
            part: 0,
            step: GjStep::Parts,
            t: GjTab::default(),
            bsc: GjScan::default(),
            psc: GjScan::default(),
            bits: ptr::null_mut(),
            ord: 0,
            bord: 0,
            bhash: 0,
            bh: GjRecHdr::default(),
            bkey: ptr::null(),
            bpay: ptr::null(),
            pending: false,
            beof: false,
        }
    }
}

pub(crate) struct GjCursor {
    pub(crate) tab: *mut GjTab,
    pub(crate) key: *const u8,
    pub(crate) klen: u32,
    pub(crate) hash: u64,
    pub(crate) next: u32,
    pub(crate) unmatched: bool,
    pub(crate) bits: *mut c_void,
    pub(crate) ord: u64,
    pub(crate) pair: CSiftJoinPair,
    pub(crate) pending_row: *mut GjRow,
    pub(crate) pending_cand: CSiftJoinPair,
}

impl Default for GjCursor {
    fn default() -> Self {
        Self {
            tab: ptr::null_mut(),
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

/// Rust-owned state behind opaque `SiftGraceJoin` handle.
#[derive(Debug)]
pub struct GraceJoinHandle {
    pub(crate) inner: Box<GraceJoin>,
}

pub(crate) struct GraceJoin {
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) jtype: u32,
    pub(crate) budget: u64,
    pub(crate) expect: u64,
    pub(crate) level: u32,
    pub(crate) cursor: GjCursor,
    pub(crate) tab: GjTab,
    pub(crate) bset: *mut c_void,
    pub(crate) pset: *mut c_void,
    pub(crate) null_bset: *mut c_void,
    pub(crate) null_sc: GjScan,
    pub(crate) null_tail_started: bool,
    pub(crate) res_bord: u32,
    pub(crate) res_tail_done: bool,
    pub(crate) resident: u32,
    pub(crate) probing: bool,
    pub(crate) joining: bool,
    pub(crate) has_filter: bool,
    pub(crate) frames: Vec<GjFrame>,
    pub(crate) rec: Vec<u8>,
    pub(crate) st: CSiftGraceStats,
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
pub(crate) const fn gj_preserves_probe(t: u32) -> bool {
    t == SGJ_LEFT || t == SGJ_FULL || t == SGJ_ANTI
}

#[inline]
pub(crate) const fn gj_preserves_build(t: u32) -> bool {
    t == SGJ_RIGHT || t == SGJ_FULL
}

#[inline]
pub(crate) fn gj_tab_bytes(t: &GjTab) -> u64 {
    u64::from(t.rcap) * (size_of::<GjRow>() as u64) + u64::from(t.hcap) * 4 + t.arena_bytes
}

#[inline]
pub(crate) fn gj_hash(level: u32, key: *const u8, klen: u32) -> u64 {
    // SAFETY: caller guarantees `key` holds `klen as usize` readable elements when non-null.
    let bytes = unsafe { crate::guard::opt_slice(key, klen as usize) };
    let seed = (u64::from(level) + 1000).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut h = (hash_bytes(bytes) ^ seed).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    h ^= h >> 32;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^ (h >> 31)
}

#[inline]
pub(crate) fn check_interrupt(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: reads PG volatile interrupt flag, then handles interrupts via `SIFT_HOST_TRY`.
    if unsafe { sift_host_interrupt_pending() } {
        // SAFETY: `sift_host_check_interrupts` runs `CHECK_FOR_INTERRUPTS()` inside `SIFT_HOST_TRY`.
        unsafe { sift_host_check_interrupts(err) }
    } else {
        SiftStatus::Ok
    }
}

fn gj_check_row(klen: u32, plen: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let hdr_max = size_of::<GjChunkHdr>().max(size_of::<GjRecHdr>()) as u64;
    let need = u64::from(klen) + u64::from(plen) + hdr_max;
    if need > MAX_ALLOC_SIZE {
        set_err(
            err,
            SiftStatus::ErrLimit,
            "a row of a hash join exceeds 1 GB",
        );
        return SiftStatus::ErrLimit;
    }
    SiftStatus::Ok
}

impl GjTab {
    pub(crate) fn init(&mut self, budget: u64) {
        *self = Self::default();
        self.chunk_size = (budget / 8).clamp(GJ_MIN_CHUNK, GJ_MAX_CHUNK) as u32;
    }

    pub(crate) unsafe fn free_all(&mut self) {
        let mut c = self.chunks;
        while !c.is_null() {
            // SAFETY: `c` is a live host allocation.
            let next = unsafe { (*c).next };
            // SAFETY: frees chunk.
            unsafe { sift_host_free(c.cast()) };
            c = next;
        }
        if !self.rows.is_null() {
            // SAFETY: frees rows array.
            unsafe { sift_host_free(self.rows.cast()) };
        }
        if !self.head.is_null() {
            // SAFETY: frees head array.
            unsafe { sift_host_free(self.head.cast()) };
        }
        *self = Self::default();
    }

    pub(crate) fn row_cost(&self, klen: u32, plen: u32) -> u64 {
        let mut c = u64::from(klen) + u64::from(plen) + GJ_ROW_OVERHEAD;
        if self.nrows + 1 > self.rcap {
            let ncap = u64::from(self.rcap.saturating_mul(2).max(64));
            c += ncap * (size_of::<GjRow>() as u64) + next_pow2_u64(ncap) * 4;
        }
        c
    }

    pub(crate) unsafe fn rehash(
        &mut self,
        cx: *mut HostMemCtx,
        hcap: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        if !self.head.is_null() {
            // SAFETY: frees old head table.
            unsafe { sift_host_free(self.head.cast()) };
            self.head = ptr::null_mut();
            self.hcap = 0;
        }
        // SAFETY: PG_TRY-wrapped huge zeroed alloc in `cx`.
        let h =
            unsafe { sift_host_alloc_huge(cx, (hcap as usize) * 4, 8, true, err) }.cast::<u32>();
        if h.is_null() {
            return SiftStatus::ErrOom;
        }
        let mask = hcap - 1;
        for i in 0..self.nrows {
            if (i & 1023) == 0 {
                let st = check_interrupt(err);
                if st != SiftStatus::Ok {
                    // SAFETY: frees partial head table.
                    unsafe { sift_host_free(h.cast()) };
                    return st;
                }
            }
            // SAFETY: `i < self.nrows <= self.rcap` and `b < hcap`.
            unsafe {
                let r = &mut *self.rows.add(i as usize);
                let b = (r.hash as u32) & mask;
                r.next = *h.add(b as usize);
                *h.add(b as usize) = i + 1;
            }
        }
        self.head = h;
        self.hcap = hcap;
        SiftStatus::Ok
    }

    pub(crate) unsafe fn insert(
        &mut self,
        cx: *mut HostMemCtx,
        hash: u64,
        key: *const u8,
        klen: u32,
        payload: *const u8,
        plen: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        let len = (klen as usize) + (plen as usize);
        if self.nrows == self.rcap {
            let ncap = self.rcap.saturating_mul(2).max(64);
            let bytes = (ncap as usize) * size_of::<GjRow>();
            // SAFETY: PG_TRY-wrapped huge alloc/realloc in `cx`.
            let nr = unsafe {
                if self.rows.is_null() {
                    sift_host_alloc_huge(cx, bytes, 8, false, err)
                } else {
                    sift_host_realloc_huge(self.rows.cast(), bytes, err)
                }
            }
            .cast::<GjRow>();
            if nr.is_null() {
                return SiftStatus::ErrOom;
            }
            self.rows = nr;
            self.rcap = ncap;
        }
        if self.hcap < self.rcap {
            // SAFETY: rehashes to `self.rcap`.
            crate::try_status!(unsafe { self.rehash(cx, self.rcap, err) });
        }
        let mut c = self.chunks;
        // SAFETY: `c` is valid when non-null.
        let need_chunk = c.is_null() || unsafe { ((*c).size - (*c).used) as usize } < len;
        if need_chunk {
            let sz = (self.chunk_size as usize).max(size_of::<GjChunkHdr>() + len);
            // SAFETY: PG_TRY-wrapped alloc in `cx`.
            let nc = unsafe { sift_host_alloc_huge(cx, sz, 8, false, err) }.cast::<GjChunkHdr>();
            if nc.is_null() {
                return SiftStatus::ErrOom;
            }
            // SAFETY: initializes new chunk header.
            unsafe {
                (*nc).size = (sz - size_of::<GjChunkHdr>()) as u32;
                (*nc).used = 0;
                (*nc).next = self.chunks;
            }
            self.chunks = nc;
            self.arena_bytes += sz as u64;
            c = nc;
        }
        // SAFETY: `c` has at least `len` writable bytes past header + `used`.
        let dst = unsafe {
            let base = c.add(1).cast::<u8>().add((*c).used as usize);
            if klen > 0 {
                ptr::copy_nonoverlapping(key, base, klen as usize);
            }
            if plen > 0 {
                ptr::copy_nonoverlapping(payload, base.add(klen as usize), plen as usize);
            }
            (*c).used += len as u32;
            base
        };
        let b = ((hash as u32) & (self.hcap - 1)) as usize;
        // SAFETY: `self.nrows < self.rcap` and `b < self.hcap`.
        unsafe {
            let r = &mut *self.rows.add(self.nrows as usize);
            r.hash = hash;
            r.data = dst;
            r.klen = klen;
            r.plen = plen;
            r.matched = 0;
            r.next = *self.head.add(b);
            self.nrows += 1;
            *self.head.add(b) = self.nrows;
        }
        SiftStatus::Ok
    }
}

impl GjScan {
    pub(crate) unsafe fn free(&mut self) {
        if !self.buf.is_null() {
            // SAFETY: frees scan buffer.
            unsafe { sift_host_free(self.buf.cast()) };
            self.buf = ptr::null_mut();
        }
        self.cap = 0;
    }
}

impl GjFrame {
    pub(crate) unsafe fn free_part(&mut self) {
        // SAFETY: frees partition hash table, scan buffers, and chunk bitset.
        unsafe {
            self.t.free_all();
            self.bsc.free();
            self.psc.free();
            if !self.bits.is_null() {
                sift_agg2_gj_bits_close(self.bits);
                self.bits = ptr::null_mut();
            }
        }
    }

    pub(crate) unsafe fn part_done(&mut self) {
        // SAFETY: releases buffers and drops partition spill files.
        unsafe {
            self.free_part();
            sift_agg2_spill_drop(self.bset, self.part);
            sift_agg2_spill_drop(self.pset, self.part);
        }
        self.step = GjStep::Parts;
    }
}

impl GraceJoin {
    pub(crate) fn note_peak(&mut self) {
        self.st.peak_bytes = self.st.peak_bytes.max(gj_tab_bytes(&self.tab));
    }

    pub(crate) fn nparts_for(&self, expect: u64) -> u32 {
        let want = expect
            .checked_div(self.budget)
            .map_or(u64::from(SIFT_SPILL_MAX_PARTS), |q| q + 1);
        let mut n = SIFT_SPILL_MIN_PARTS;
        while n < SIFT_SPILL_MAX_PARTS && u64::from(n) < want.saturating_mul(2) {
            n <<= 1;
        }
        let cap = (self.budget / (2 * 8192)).max(u64::from(SIFT_SPILL_MIN_PARTS)) as u32;
        n.min(cap)
    }

    pub(crate) unsafe fn put_rec(
        &mut self,
        s: *mut c_void,
        part: u32,
        hash: u64,
        key: *const u8,
        klen: u32,
        payload: *const u8,
        plen: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        self.rec.clear();
        self.rec.reserve(8 + klen as usize + plen as usize);
        self.rec.extend_from_slice(&klen.to_ne_bytes());
        self.rec.extend_from_slice(&plen.to_ne_bytes());
        if klen > 0 {
            // SAFETY: `key` has `klen` readable bytes.
            self.rec
                .extend_from_slice(unsafe { slice::from_raw_parts(key, klen as usize) });
        }
        if plen > 0 {
            // SAFETY: `payload` has `plen` readable bytes.
            self.rec
                .extend_from_slice(unsafe { slice::from_raw_parts(payload, plen as usize) });
        }
        // SAFETY: PG_TRY-wrapped spill put.
        unsafe { sift_agg2_spill_put(s, part, hash, self.rec.as_ptr(), self.rec.len() as u32, err) }
    }

    pub(crate) unsafe fn next_rec(
        s: *mut c_void,
        part: u32,
        sc: &mut GjScan,
        err: *mut SiftErrBuf,
    ) -> Result<Option<(u64, GjRecHdr, *const u8, *const u8)>, SiftStatus> {
        let st = check_interrupt(err);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        // SAFETY: PG_TRY-wrapped spill get.
        let Some((hash, _len)) =
            (unsafe { spill_get_next(s, part, &mut sc.buf, &mut sc.cap, err)? })
        else {
            return Ok(None);
        };
        // SAFETY: `sc.buf` has at least 8 + klen + plen readable bytes.
        let (h, key, pay) = unsafe {
            let mut kb = [0u8; 4];
            let mut pb = [0u8; 4];
            ptr::copy_nonoverlapping(sc.buf, kb.as_mut_ptr(), 4);
            ptr::copy_nonoverlapping(sc.buf.add(4), pb.as_mut_ptr(), 4);
            let h = GjRecHdr {
                klen: u32::from_ne_bytes(kb),
                plen: u32::from_ne_bytes(pb),
            };
            let key = sc.buf.add(8);
            let pay = key.add(h.klen as usize);
            (h, key, pay)
        };
        Ok(Some((hash, h, key, pay)))
    }

    pub(crate) unsafe fn probe_step(
        &mut self,
        pair_out: *mut CSiftJoinPair,
        err: *mut SiftErrBuf,
    ) -> c_int {
        while self.cursor.next != 0 {
            if check_interrupt(err) != SiftStatus::Ok {
                return GJ_ACT_ERR;
            }
            // SAFETY: `self.cursor.tab` is valid and `next - 1 < tab.nrows`.
            let r_ptr = unsafe { (*self.cursor.tab).rows.add((self.cursor.next - 1) as usize) };
            // SAFETY: `r_ptr` is valid.
            let r = unsafe { *r_ptr };
            self.cursor.next = r.next;
            if r.hash != self.cursor.hash || r.klen != self.cursor.klen {
                continue;
            }
            if self.cursor.klen > 0 {
                // SAFETY: both key buffers have `klen` readable bytes.
                let eq = unsafe {
                    slice::from_raw_parts(r.data, self.cursor.klen as usize)
                        == slice::from_raw_parts(self.cursor.key, self.cursor.klen as usize)
                };
                if !eq {
                    continue;
                }
            }
            let mut cand = self.cursor.pair;
            // SAFETY: `r.data + klen` points to `r.plen` build payload bytes.
            cand.build = unsafe { r.data.add(self.cursor.klen as usize) };
            cand.blen = r.plen;
            if self.has_filter {
                self.cursor.pending_row = r_ptr;
                self.cursor.pending_cand = cand;
                // SAFETY: `pair_out` is writable.
                unsafe {
                    *pair_out = cand;
                }
                return GJ_ACT_EVAL_MATCH;
            }
            // SAFETY: records matched pair directly.
            return unsafe { self.record_match(r_ptr, cand, pair_out, err) };
        }
        if !self.cursor.unmatched {
            return GJ_ACT_NONE;
        }
        self.cursor.unmatched = false;
        // SAFETY: `pair_out` is writable.
        unsafe {
            *pair_out = self.cursor.pair;
        }
        GJ_ACT_EMIT
    }

    pub(crate) unsafe fn record_match(
        &mut self,
        r_ptr: *mut GjRow,
        cand: CSiftJoinPair,
        pair_out: *mut CSiftJoinPair,
        err: *mut SiftErrBuf,
    ) -> c_int {
        // SAFETY: `r_ptr` is valid.
        unsafe {
            (*r_ptr).matched = 1;
        }
        self.cursor.unmatched = false;
        if !self.cursor.bits.is_null() {
            // SAFETY: PG_TRY-wrapped bit set.
            crate::try_status!(unsafe { sift_agg2_gj_bits_set(self.cursor.bits, self.cursor.ord, err) } => GJ_ACT_ERR);
            self.cursor.bits = ptr::null_mut();
        }
        if self.jtype == SGJ_SEMI || self.jtype == SGJ_ANTI {
            self.cursor.next = 0;
        }
        if self.jtype == SGJ_ANTI {
            return GJ_ACT_NONE;
        }
        let mut out = self.cursor.pair;
        if self.jtype != SGJ_SEMI {
            out.build = cand.build;
            out.blen = cand.blen;
        }
        // SAFETY: `pair_out` is writable.
        unsafe {
            *pair_out = out;
        }
        GJ_ACT_EMIT
    }

    unsafe fn cleanup(&mut self) {
        // SAFETY: frees all PG-context buffers and spill sets owned by `self`.
        unsafe {
            self.tab.free_all();
            for f in &mut self.frames {
                f.free_part();
                if f.level > 0 {
                    sift_agg2_spill_free(f.bset);
                    sift_agg2_spill_free(f.pset);
                }
            }
            self.frames.clear();
            if !self.bset.is_null() {
                sift_agg2_spill_free(self.bset);
                self.bset = ptr::null_mut();
            }
            if !self.pset.is_null() {
                sift_agg2_spill_free(self.pset);
                self.pset = ptr::null_mut();
            }
            self.null_sc.free();
            if !self.null_bset.is_null() {
                sift_agg2_spill_free(self.null_bset);
                self.null_bset = ptr::null_mut();
            }
        }
    }
}

impl Drop for GraceJoin {
    fn drop(&mut self) {
        // SAFETY: idempotent cleanup of all PG-context allocations and spill sets.
        unsafe { self.cleanup() };
    }
}

/* ---- C-ABI exports ---- */

/// Allocates a new Rust-backed `GraceJoinHandle`.
pub(crate) fn sift_rs_gjoin_create(
    cx: *mut HostMemCtx,
    jtype: u32,
    hash_mem_bytes: u64,
    est_build_bytes: u64,
) -> *mut GraceJoinHandle {
    let budget = (hash_mem_bytes / 2).max(GJ_MIN_BUDGET);
    let mut tab = GjTab::default();
    tab.init(budget);
    let inner = Box::new(GraceJoin {
        cx,
        jtype,
        budget,
        expect: est_build_bytes,
        level: 0,
        cursor: GjCursor::default(),
        tab,
        bset: ptr::null_mut(),
        pset: ptr::null_mut(),
        null_bset: ptr::null_mut(),
        null_sc: GjScan::default(),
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
    Box::into_raw(Box::new(GraceJoinHandle { inner }))
}

/// Drops a `GraceJoinHandle` (registered with `sift_rs_own`).
///
/// # Safety
/// `p` must be a live pointer returned by `sift_rs_gjoin_create` (called once).
pub(crate) unsafe extern "C" fn sift_rs_gjoin_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: reclaims Box allocated by `sift_rs_gjoin_create`.
        drop(unsafe { Box::from_raw(p.cast::<GraceJoinHandle>()) });
    }
}

/// Marks whether the join has an external residual filter predicate.
///
/// # Safety
/// `h` must be valid.
pub(crate) unsafe fn sift_rs_gjoin_set_has_filter(h: *mut GraceJoinHandle, has_filter: bool) {
    // SAFETY: `h` is valid.
    unsafe {
        (*h).inner.has_filter = has_filter;
    }
}

/// Inserts one build-side row into the Grace hash join.
///
/// # Safety
/// `h`, `key`, `payload`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_gjoin_build(
    h: *mut GraceJoinHandle,
    key: *const u8,
    klen: u32,
    key_null: bool,
    payload: *const u8,
    plen: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `h` is valid.
    let j = unsafe { &mut *(*h).inner };
    if j.probing {
        set_err(
            err,
            SiftStatus::ErrInvariant,
            "hash join: build row after the probe began",
        );
        return SiftStatus::ErrInvariant;
    }
    if key_null {
        if !gj_preserves_build(j.jtype) {
            return SiftStatus::Ok;
        }
        crate::try_status!(gj_check_row(0, plen, err));
        j.st.build_rows += 1;
        if j.null_bset.is_null() {
            // SAFETY: PG_TRY-wrapped spill create.
            crate::try_status!(unsafe { sift_agg2_spill_create(j.cx, 2, &mut j.null_bset, err) });
        }
        // SAFETY: writes NULL-key build row.
        return unsafe { j.put_rec(j.null_bset, 0, 0, ptr::null(), 0, payload, plen, err) };
    }
    crate::try_status!(gj_check_row(klen, plen, err));
    j.st.build_rows += 1;
    let hash = gj_hash(j.level, key, klen);
    loop {
        if !j.bset.is_null() {
            // SAFETY: `j.bset` is valid.
            let part = spill_part_of(hash, unsafe { sift_spill_nparts_of(j.bset) });
            if part != j.resident {
                // SAFETY: spills non-resident row.
                return unsafe { j.put_rec(j.bset, part, hash, key, klen, payload, plen, err) };
            }
        }
        if j.level < SIFT_GJOIN_MAX_LEVEL
            && j.tab.nrows > 0
            && gj_tab_bytes(&j.tab) + j.tab.row_cost(klen, plen) > j.budget
        {
            // SAFETY: evicts build table into partitions.
            crate::try_status!(unsafe { j.evict(err) });
            continue;
        }
        break;
    }
    // SAFETY: inserts build row into resident table.
    let st = unsafe { j.tab.insert(j.cx, hash, key, klen, payload, plen, err) };
    if st == SiftStatus::Ok {
        j.note_peak();
    }
    st
}

/// Completes build phase and creates probe spill set if build spilled.
///
/// # Safety
/// `h` and `err` must be valid.
pub(crate) unsafe fn sift_rs_gjoin_build_done(
    h: *mut GraceJoinHandle,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `h` is valid.
    let j = unsafe { &mut *(*h).inner };
    j.probing = true;
    if !j.bset.is_null() {
        // SAFETY: `j.bset` is valid.
        let nparts = unsafe { sift_spill_nparts_of(j.bset) };
        // SAFETY: PG_TRY-wrapped spill create.
        return unsafe { sift_agg2_spill_create(j.cx, nparts, &mut j.pset, err) };
    }
    SiftStatus::Ok
}

/// Feeds one probe-side row.
///
/// # Safety
/// `h`, `key`, `payload`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_gjoin_probe(
    h: *mut GraceJoinHandle,
    key: *const u8,
    klen: u32,
    key_null: bool,
    payload: *const u8,
    plen: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `h` is valid.
    let j = unsafe { &mut *(*h).inner };
    if !j.probing {
        set_err(
            err,
            SiftStatus::ErrInvariant,
            "hash join: probe row before the build side is done",
        );
        return SiftStatus::ErrInvariant;
    }
    j.st.probe_rows += 1;
    if key_null {
        // SAFETY: starts cursor with no build table.
        return unsafe {
            j.cursor_start(
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                payload,
                plen,
                ptr::null_mut(),
                0,
                err,
            )
        };
    }
    crate::try_status!(gj_check_row(klen, plen, err));
    let hash = gj_hash(j.level, key, klen);
    if !j.pset.is_null() {
        // SAFETY: `j.pset` is valid.
        let part = spill_part_of(hash, unsafe { sift_spill_nparts_of(j.pset) });
        if part != j.resident {
            // SAFETY: spills non-resident probe row.
            return unsafe { j.put_rec(j.pset, part, hash, key, klen, payload, plen, err) };
        }
    }
    let tab_ptr = ptr::addr_of_mut!(j.tab);
    // SAFETY: starts probe cursor against resident table.
    unsafe {
        j.cursor_start(
            tab_ptr,
            hash,
            key,
            klen,
            payload,
            plen,
            ptr::null_mut(),
            0,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn spill_get_next(
    set: *mut c_void,
    part: u32,
    buf: &mut *mut u8,
    cap: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<Option<(u64, u32)>, SiftStatus> {
    let mut hash = 0u64;
    let mut len = 0u32;
    let mut got = false;
    // SAFETY: PG_TRY-wrapped spill get.
    let st =
        unsafe { sift_agg2_spill_get(set, part, &mut hash, buf, cap, &mut len, &mut got, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(got.then_some((hash, len)))
}
