//! Pure-Rust lock-free open write-buffer totals table and summary header codec
//! for BM25 (`#![forbid(unsafe_code)]`).

use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering, fence};

pub const WBUF_OPEN_SLOTS: usize = 256;
pub const WBUF_OPEN_PROBES: usize = 8;
pub const SIFT_WBUF_SUMMARY_SEALED: u32 = 0x0001;
pub const SIFT_WBUF_HEADER_SIZE: usize = 104;
pub const SIFT_WBUF_SUMMARY_MAGIC_VAL: u32 = 0x5742_534D;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WbufSummaryData {
    pub magic: u32,
    pub flags: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
}

const _: () = assert!(core::mem::size_of::<WbufSummaryData>() == 24);

#[repr(C)]
#[derive(Debug, Default)]
pub struct WbufOpenSlot {
    pub tag: AtomicU64,
    pub ndocs: AtomicU64,
    pub sum_dl: AtomicU64,
}

#[inline]
pub fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
pub fn wbuf_open_tag(spc_oid: u32, db_oid: u32, rel_number: u32, seg_gen: u64) -> u64 {
    let k0 = (u64::from(spc_oid) << 32) | u64::from(db_oid);
    let k1 = u64::from(rel_number);
    let h = splitmix64(k0 ^ 0x5742_5546)
        ^ splitmix64(k1.wrapping_mul(0x9E37_79B1))
        ^ splitmix64(seg_gen);
    let even = h & !1u64;
    if even == 0 { 2 } else { even }
}

pub fn init_open_slots<'a>(mut slot_at: impl FnMut(usize) -> &'a WbufOpenSlot) {
    for i in 0..WBUF_OPEN_SLOTS {
        let s = slot_at(i);
        s.tag.store(0, Ordering::Relaxed);
        s.ndocs.store(0, Ordering::Relaxed);
        s.sum_dl.store(0, Ordering::Relaxed);
    }
}

pub fn wbuf_open_add_with<'a>(
    tag: u64,
    ndocs: u64,
    sum_dl: u64,
    slot_at: impl Fn(usize) -> &'a WbufOpenSlot,
) {
    let base = ((tag >> 1) as usize) & (WBUF_OPEN_SLOTS - 1);
    for i in 0..WBUF_OPEN_PROBES {
        let s = slot_at(base + i);
        if s.tag.load(Ordering::Acquire) == tag {
            s.ndocs.fetch_add(ndocs, Ordering::Relaxed);
            s.sum_dl.fetch_add(sum_dl, Ordering::Relaxed);
            return;
        }
    }
    for attempt in 0..1024 {
        let mut first_empty = None;
        let mut saw_busy = false;
        for i in 0..WBUF_OPEN_PROBES {
            let s = slot_at(base + i);
            let cur = s.tag.load(Ordering::Acquire);
            if cur == tag {
                s.ndocs.fetch_add(ndocs, Ordering::Relaxed);
                s.sum_dl.fetch_add(sum_dl, Ordering::Relaxed);
                return;
            }
            if cur == 1 {
                saw_busy = true;
            } else if cur == 0 && first_empty.is_none() {
                first_empty = Some(i);
            }
        }
        if saw_busy {
            if attempt >= 16 {
                std::thread::yield_now();
            } else {
                spin_loop();
            }
            continue;
        }
        if let Some(i) = first_empty {
            let s = slot_at(base + i);
            if s.tag
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                s.ndocs.store(ndocs, Ordering::Relaxed);
                s.sum_dl.store(sum_dl, Ordering::Relaxed);
                fence(Ordering::Release);
                s.tag.store(tag, Ordering::Release);
                return;
            }
            spin_loop();
            continue;
        }
        let s = slot_at(base);
        let cur = s.tag.load(Ordering::Acquire);
        if cur == tag {
            s.ndocs.fetch_add(ndocs, Ordering::Relaxed);
            s.sum_dl.fetch_add(sum_dl, Ordering::Relaxed);
            return;
        }
        if (cur & 1) == 0
            && s.tag
                .compare_exchange(cur, 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            s.ndocs.store(ndocs, Ordering::Relaxed);
            s.sum_dl.store(sum_dl, Ordering::Relaxed);
            fence(Ordering::Release);
            s.tag.store(tag, Ordering::Release);
            return;
        }
        spin_loop();
    }
}

pub fn wbuf_open_clear_with<'a>(tag: u64, slot_at: impl Fn(usize) -> &'a WbufOpenSlot) {
    let base = ((tag >> 1) as usize) & (WBUF_OPEN_SLOTS - 1);
    for i in 0..WBUF_OPEN_PROBES {
        let s = slot_at(base + i);
        let _ = s
            .tag
            .compare_exchange(tag, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

pub fn wbuf_open_totals_with<'a>(
    tag: u64,
    slot_at: impl Fn(usize) -> &'a WbufOpenSlot,
) -> Option<(u64, u64)> {
    let base = ((tag >> 1) as usize) & (WBUF_OPEN_SLOTS - 1);
    for attempt in 0..64 {
        let mut found = false;
        let mut retry = false;
        let (mut tot_nd, mut tot_dl) = (0u64, 0u64);
        for i in 0..WBUF_OPEN_PROBES {
            let s = slot_at(base + i);
            let cur = s.tag.load(Ordering::Acquire);
            if cur == 1 {
                retry = true;
                break;
            }
            if cur == tag {
                fence(Ordering::Acquire);
                let nd = s.ndocs.load(Ordering::Relaxed);
                let dl = s.sum_dl.load(Ordering::Relaxed);
                fence(Ordering::Acquire);
                if s.tag.load(Ordering::Acquire) != tag {
                    retry = true;
                    break;
                }
                tot_nd += nd;
                tot_dl += dl;
                found = true;
            }
        }
        if !retry {
            return found.then_some((tot_nd, tot_dl));
        }
        if attempt >= 16 {
            std::thread::yield_now();
        } else {
            spin_loop();
        }
    }
    None
}

pub fn decode_wbuf_summary(page: &[u8], summary_off: usize, magic: u32) -> Option<WbufSummaryData> {
    let end = summary_off.checked_add(24)?;
    let b = page.get(summary_off..end)?;
    let m = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    if m != magic {
        return None;
    }
    Some(WbufSummaryData {
        magic: m,
        flags: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        ndocs: u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]),
        sum_dl: u64::from_le_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]),
    })
}
