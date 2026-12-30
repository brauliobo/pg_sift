//! Pure-Rust Format 1 liveness page layout checks and bitmap walk state (`#![forbid(unsafe_code)]`).

use crate::dir_substrate::wire::SiftPageType;
use sift_abi::align::align8;
use sift_abi::bytes::{u16_at, u32_at, u64_at};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};

pub const LIVE_HDR_SIZE: usize = 8;
pub const SIFT_PAGE_DATA_OFFSET: usize = 24;
pub const SIFT_PAGE_SPECIAL_SIZE: usize = 16;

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
pub const fn live_start(nsb: u32) -> usize {
    LIVE_HDR_SIZE + align8((nsb as usize).div_ceil(8))
}

#[inline]
pub const fn live_total_bytes_of(nsb: u32, nbits: u64) -> u64 {
    live_start(nsb) as u64 + nbits.div_ceil(8)
}

#[inline]
pub const fn page_bytes_of(nsb: u32, nbits: u64, i: u32) -> u32 {
    let lo = i as u64 * (SIFT_PAGE_PAYLOAD as u64);
    let total = live_total_bytes_of(nsb, nbits);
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

pub fn page_layout_ok(page: &[u8; BLCKSZ]) -> bool {
    let pd_lower = usize::from(u16_at(page, 12));
    let pd_upper = usize::from(u16_at(page, 14));
    let pd_special = usize::from(u16_at(page, 16));
    pd_special == BLCKSZ - SIFT_PAGE_SPECIAL_SIZE
        && pd_lower >= SIFT_PAGE_DATA_OFFSET
        && pd_lower <= pd_upper
        && pd_upper == pd_special
}

#[inline]
pub fn page_used(page: &[u8; BLCKSZ]) -> u32 {
    u32::from(u16_at(page, 12)).saturating_sub(SIFT_PAGE_DATA_OFFSET as u32)
}

#[inline]
pub fn header_ok_of(nsb: u32, nbits: u64, i: u32, page: &[u8; BLCKSZ]) -> bool {
    page_layout_ok(page) && page_used(page) == page_bytes_of(nsb, nbits, i)
}

pub fn special_ok(page: &[u8; BLCKSZ], generation: u64) -> bool {
    let sp = &page[BLCKSZ - SIFT_PAGE_SPECIAL_SIZE..];
    let ptype = u16_at(sp, 0);
    let flags = u16_at(sp, 2);
    let part_id = u32_at(sp, 4);
    let gen_val = u64_at(sp, 8);
    ptype == SiftPageType::Live as u16 && flags == 0 && part_id == 0 && gen_val == generation
}

pub fn any_cleared(buf: &[u8], buf_first: u64, first: u64, end: u64) -> bool {
    let mut r = first;
    loop {
        if r >= end {
            break;
        }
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

#[inline]
pub const fn popcnt_u8(mut x: u8) -> u32 {
    x = (x & 0x55) + ((x >> 1) & 0x55);
    x = (x & 0x33) + ((x >> 2) & 0x33);
    ((x + (x >> 4)) & 0x0F) as u32
}

#[derive(Debug)]
pub struct LiveWalkState<'a> {
    pub nsb: u32,
    pub nbits: u64,
    pub units: &'a [CSiftLiveUnit],
    pub u: usize,
    pub u_found: bool,
    pub head: Vec<u8>,
    pub live: u64,
    pub audit: CSiftLiveAudit,
}

impl<'a> LiveWalkState<'a> {
    pub fn new(nsb: u32, nbits: u64, units: &'a [CSiftLiveUnit]) -> Self {
        Self {
            nsb,
            nbits,
            units,
            u: 0,
            u_found: false,
            head: vec![0u8; live_start(nsb)],
            live: 0,
            audit: CSiftLiveAudit {
                first_damaged: INVALID_BLOCK_NUMBER,
                ..CSiftLiveAudit::default()
            },
        }
    }

    pub fn unit_done(&mut self) {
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

    pub fn walk_bits(&mut self, i: u32, image: &[u8], nbytes: u32) {
        let p0 = i as u64 * (SIFT_PAGE_PAYLOAD as u64);
        let s = live_start(self.nsb) as u64;
        let bits_bytes = self.nbits.div_ceil(8);
        let p1 = p0 + u64::from(nbytes);
        if p1 <= s {
            return;
        }
        let b0 = p0.max(s) - s;
        let b1 = p1.min(s + bits_bytes) - s;
        if b1 <= b0 {
            return;
        }
        let whole = self.nbits / 8;
        let bits_off = (s + b0 - p0) as usize;
        let bits = &image[bits_off..bits_off + (b1 - b0) as usize];
        let first = b0 * 8;
        let whole_end = b1.min(whole);
        if whole_end > b0 {
            for &b in &bits[..(whole_end - b0) as usize] {
                self.live += u64::from(popcnt_u8(b));
            }
        }
        let rem = (self.nbits % 8) as u32;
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
                ub1.min((b1 * 8).min(self.nbits)),
            );
            if ub1 > b1 * 8 {
                break;
            }
            self.unit_done();
        }
    }

    pub fn walk_page(&mut self, i: u32, image: &[u8], nbytes: u32) {
        let p0 = i as u64 * (SIFT_PAGE_PAYLOAD as u64);
        let s = live_start(self.nsb) as u64;
        if p0 < s {
            let copy_len = u64::from(nbytes).min(s - p0) as usize;
            self.head[p0 as usize..p0 as usize + copy_len].copy_from_slice(&image[..copy_len]);
        }
        self.walk_bits(i, image, nbytes);
    }

    pub fn finish(&mut self) {
        while self.u < self.units.len() {
            self.unit_done();
        }
        self.audit.cleared = self.nbits - self.live;
        let ndead_u32 = self.audit.cleared as u32;
        self.head[4..8].copy_from_slice(&ndead_u32.to_le_bytes());
    }
}
