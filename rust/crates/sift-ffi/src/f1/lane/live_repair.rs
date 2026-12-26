//! Live C-ABI cutover for `src/core/f1/live/repair.c` (deleted), backed by `sift-f1-store`.

use crate::f1::store::shims::{sift_f1c_live_rewrite_page_try, sift_f1c_read_page_raw_try};
use crate::f1::store::store::rel_name;
use crate::guard::host_try;
use crate::guard::opt_slice;
use core::ffi::c_void;
use sift_abi::align::align8;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SiftPageType;

use crate::f1::common::corrupt_index_err;
use crate::f1::consts::SIFT_BLCKSZ;
use crate::f1::consts::SIFT_PAGE_DATA_OFFSET;
use crate::f1::consts::SIFT_PAGE_PAYLOAD;
use crate::f1::consts::SIFT_PAGE_SPECIAL_SIZE;
use crate::ffi_guard;

const LIVE_HDR_SIZE: usize = 8;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLive {
    pub index: *mut c_void,
    pub generation: u64,
    pub first: u32,
    pub npages: u32,
    pub nsb: u32,
    pub _pad: u32,
    pub nbits: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLiveUnit {
    pub sbidx: u32,
    pub nrows: u32,
    pub rank_base: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLiveAudit {
    pub pages_damaged: u32,
    pub first_damaged: u32,
    pub units_lost: u32,
    pub _pad: u32,
    pub cleared: u64,
    pub ndead_header: u64,
    pub pages_written: u32,
    pub _pad2: u32,
}

#[inline]
const fn live_start(nsb: u32) -> usize {
    LIVE_HDR_SIZE + align8((nsb as usize).div_ceil(8))
}

#[inline]
const fn live_total_bytes(l: &CSiftLive) -> u64 {
    live_start(l.nsb) as u64 + l.nbits.div_ceil(8)
}

#[inline]
const fn page_bytes(l: &CSiftLive, i: u32) -> u32 {
    let lo = i as u64 * (SIFT_PAGE_PAYLOAD as u64);
    let total = live_total_bytes(l);
    if lo >= total {
        0
    } else {
        let rem = total - lo;
        if rem > (SIFT_PAGE_PAYLOAD as u64) {
            SIFT_PAGE_PAYLOAD as u32
        } else {
            rem as u32
        }
    }
}

fn page_layout_ok(page: &[u8; SIFT_BLCKSZ]) -> bool {
    let pd_lower = usize::from(u16_at(page, 12));
    let pd_upper = usize::from(u16_at(page, 14));
    let pd_special = usize::from(u16_at(page, 16));
    pd_special == SIFT_BLCKSZ - SIFT_PAGE_SPECIAL_SIZE
        && pd_lower >= SIFT_PAGE_DATA_OFFSET
        && pd_lower <= pd_upper
        && pd_upper == pd_special
}

fn page_used(page: &[u8; SIFT_BLCKSZ]) -> u32 {
    u32::from(u16_at(page, 12)).saturating_sub(SIFT_PAGE_DATA_OFFSET as u32)
}

fn header_ok(l: &CSiftLive, i: u32, page: &[u8; SIFT_BLCKSZ]) -> bool {
    page_layout_ok(page) && page_used(page) == page_bytes(l, i)
}

fn special_ok(page: &[u8; SIFT_BLCKSZ], generation: u64) -> bool {
    let sp = &page[SIFT_BLCKSZ - SIFT_PAGE_SPECIAL_SIZE..];
    let ptype = u16_at(sp, 0);
    let flags = u16_at(sp, 2);
    let part_id = u32_at(sp, 4);
    let gen_val = u64_at(sp, 8);
    ptype == SiftPageType::Live as u16 && flags == 0 && part_id == 0 && gen_val == generation
}

fn any_cleared(buf: &[u8], buf_first: u64, first: u64, end: u64) -> bool {
    let mut r = first;
    while r < end {
        let at = (r - buf_first) as usize;
        if r.is_multiple_of(8) && r + 8 <= end && buf[at / 8] == 0xFF {
            r += 8;
            continue;
        }
        if ((buf[at / 8] >> (r % 8)) & 1) == 0 {
            return true;
        }
        r += 1;
    }
    false
}

/// Scalar byte popcount (never emits POPCNT instruction on x86-64 baseline).
#[inline]
const fn popcnt_u8(mut x: u8) -> u32 {
    x = (x & 0x55) + ((x >> 1) & 0x55);
    x = (x & 0x33) + ((x >> 2) & 0x33);
    ((x + (x >> 4)) & 0x0F) as u32
}

struct LiveWalk<'a> {
    l: &'a CSiftLive,
    units: &'a [CSiftLiveUnit],
    u: usize,
    u_found: bool,
    head: Vec<u8>,
    live: u64,
    audit: CSiftLiveAudit,
}

impl<'a> LiveWalk<'a> {
    fn unit_done(&mut self) {
        let u = &self.units[self.u];
        self.u += 1;
        let dirty = &mut self.head[LIVE_HDR_SIZE..];
        let byte_idx = (u.sbidx / 8) as usize;
        let bit = 1u8 << (u.sbidx % 8);
        if (dirty[byte_idx] & bit) == 0 && self.u_found {
            dirty[byte_idx] |= bit;
            self.audit.units_lost += 1;
        }
        self.u_found = false;
    }

    fn walk_bits(&mut self, i: u32, image: &[u8], nbytes: u32) {
        let p0 = i as u64 * (SIFT_PAGE_PAYLOAD as u64);
        let s = live_start(self.l.nsb) as u64;
        let bits_bytes = self.l.nbits.div_ceil(8);
        let p1 = p0 + u64::from(nbytes);
        if p1 <= s {
            return;
        }
        let b0 = p0.max(s) - s;
        let b1 = p1.min(s + bits_bytes) - s;
        if b1 <= b0 {
            return;
        }
        let whole = self.l.nbits / 8;
        let bits_off = (s + b0 - p0) as usize;
        let bits = &image[bits_off..bits_off + (b1 - b0) as usize];
        let first = b0 * 8;
        let whole_end = b1.min(whole);
        if whole_end > b0 {
            for &b in &bits[..(whole_end - b0) as usize] {
                self.live += u64::from(popcnt_u8(b));
            }
        }
        let rem = (self.l.nbits % 8) as u32;
        if b1 > whole && rem != 0 {
            let mask = (1u8 << rem) - 1;
            self.live += u64::from(popcnt_u8(bits[(whole - b0) as usize] & mask));
        }
        while self.u < self.units.len() {
            let u = &self.units[self.u];
            let ub1 = u.rank_base + u64::from(u.nrows);
            if u.rank_base >= b1 * 8 {
                break;
            }
            self.u_found |= any_cleared(
                bits,
                first,
                u.rank_base.max(first),
                ub1.min((b1 * 8).min(self.l.nbits)),
            );
            if ub1 > b1 * 8 {
                break;
            }
            self.unit_done();
        }
    }

    fn walk_page(&mut self, i: u32, image: &[u8], nbytes: u32) {
        let p0 = i as u64 * (SIFT_PAGE_PAYLOAD as u64);
        let s = live_start(self.l.nsb) as u64;
        if p0 < s {
            let copy_len = u64::from(nbytes).min(s - p0) as usize;
            self.head[p0 as usize..p0 as usize + copy_len].copy_from_slice(&image[..copy_len]);
        }
        self.walk_bits(i, image, nbytes);
    }
}

fn run_live_walk<'a>(
    l: &'a CSiftLive,
    units: &'a [CSiftLiveUnit],
) -> Result<LiveWalk<'a>, sift_host::SiftError> {
    let mut prev_end = 0u64;
    for (i, u) in units.iter().enumerate() {
        if u.sbidx >= l.nsb || u.rank_base + u64::from(u.nrows) > l.nbits {
            return Err(corrupt_index_err(
                format!(
                    "sift index \"{}\" segment {} is corrupted",
                    rel_name(l.index),
                    l.generation
                ),
                format!(
                    "Unit {i} of the segment (rows {} to {} of {}, superblock {} of {}) lies outside its liveness run.",
                    u.rank_base,
                    u.rank_base + u64::from(u.nrows),
                    l.nbits,
                    u.sbidx,
                    l.nsb
                ),
            ));
        }
        if u.rank_base < prev_end {
            return Err(corrupt_index_err(
                format!(
                    "sift index \"{}\" segment {} is corrupted",
                    rel_name(l.index),
                    l.generation
                ),
                format!(
                    "Unit {i} of the segment starts at row {}, inside the unit before it.",
                    u.rank_base
                ),
            ));
        }
        prev_end = u.rank_base + u64::from(u.nrows);
    }
    let mut w = LiveWalk {
        l,
        units,
        u: 0,
        u_found: false,
        head: vec![0u8; live_start(l.nsb)],
        live: 0,
        audit: CSiftLiveAudit {
            first_damaged: INVALID_BLOCK_NUMBER,
            ..CSiftLiveAudit::default()
        },
    };
    let mut page = [0u8; SIFT_BLCKSZ];
    for i in 0..l.npages {
        let blk = l.first + i;
        let nbytes = page_bytes(l, i);
        // SAFETY: reads raw 8 KiB page copy under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_f1c_read_page_raw_try(l.index, blk, page.as_mut_ptr(), eb) })?;
        let h_ok = header_ok(l, i, &page);
        let s_ok = special_ok(&page, l.generation);
        if !h_ok && !s_ok {
            return Err(sift_host::SiftError::CorruptIndex {
                msg: format!(
                    "sift index \"{}\" segment {} is corrupted",
                    rel_name(l.index),
                    l.generation
                ),
                detail: format!(
                    "Liveness block {blk} has neither the header nor the special space of a liveness page."
                ),
            });
        }
        if !h_ok || !s_ok {
            if w.audit.pages_damaged == 0 {
                w.audit.first_damaged = blk;
            }
            w.audit.pages_damaged += 1;
        }
        let payload = &page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + nbytes as usize];
        if i == 0 {
            w.audit.ndead_header = u64::from(u32_at(payload, 4));
        }
        w.walk_page(i, payload, nbytes);
    }
    while w.u < w.units.len() {
        w.unit_done();
    }
    w.audit.cleared = l.nbits - w.live;
    let ndead_u32 = w.audit.cleared as u32;
    w.head[4..8].copy_from_slice(&ndead_u32.to_le_bytes());
    Ok(w)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_live_audit`.
pub(crate) unsafe fn sift_rs_f1_live_audit(
    l: *const CSiftLive,
    units: *const CSiftLiveUnit,
    nunits: u32,
    a_out: *mut CSiftLiveAudit,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `l` is valid.
        let lv = unsafe { &*l };
        // SAFETY: `units` holds `nunits` elements.
        let us = unsafe { opt_slice(units, nunits as usize) };
        let w = run_live_walk(lv, us)?;
        // SAFETY: `a_out` is writable.
        unsafe { *a_out = w.audit };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_live_repair`.
pub(crate) unsafe fn sift_rs_f1_live_repair(
    l: *const CSiftLive,
    units: *const CSiftLiveUnit,
    nunits: u32,
    a_out: *mut CSiftLiveAudit,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `l` is valid.
        let lv = unsafe { &*l };
        // SAFETY: `units` holds `nunits` elements.
        let us = unsafe { opt_slice(units, nunits as usize) };
        let mut w = run_live_walk(lv, us)?;
        let s = live_start(lv.nsb) as u64;
        for i in 0..lv.npages {
            let nbytes = page_bytes(lv, i);
            let p0 = i as u64 * (SIFT_PAGE_PAYLOAD as u64);
            let (h_ptr, h_len) = if p0 < s {
                let len = u64::from(nbytes).min(s - p0) as usize;
                // SAFETY: `p0 + len <= w.head.len()`.
                (unsafe { w.head.as_ptr().add(p0 as usize) }, len)
            } else {
                (core::ptr::null(), 0)
            };
            let mut written = false;
            // SAFETY: rewrites page if damaged or modified under SIFT_HOST_TRY.
            host_try(|eb| unsafe {
                sift_f1c_live_rewrite_page_try(
                    lv.index,
                    lv.first + i,
                    lv.generation,
                    nbytes,
                    h_ptr,
                    h_len,
                    &mut written,
                    eb,
                )
            })?;
            if written {
                w.audit.pages_written += 1;
            }
        }
        // SAFETY: `a_out` is writable.
        unsafe { *a_out = w.audit };
        Ok(())
    })
}
