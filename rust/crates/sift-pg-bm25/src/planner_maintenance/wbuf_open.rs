//! Lock-free DSM open write-buffer totals table and write-buffer header summaries
//! (migrated from `src/host_pg/bm25_wread.c`).

use super::pg_args;
use core::cell::Cell;
use core::ffi::c_void;
use core::hint::spin_loop;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering, fence};

use sift_abi::ffi::CRelFileLocator;
use sift_host::SiftError;

use super::pg_op;
use super::wread::wbuf_walk_totals;
use crate::SiftSegEntry;

use crate::consts::{
    SIFT_PT_WBUFHEADER, SIFT_SEG_WBUF_OPEN, SIFT_WBUF_SUMMARY_MAGIC, SIFT_WBUF_SUMMARY_OFF,
};
use sift_pg_base::abi::consts::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE};
const WBUF_OPEN_SLOTS: usize = 256;
const WBUF_OPEN_PROBES: usize = 8;
const SIFT_WBUF_SUMMARY_SEALED: u32 = 0x0001;
const SIFT_WBUF_HEADER_SIZE: usize = 104;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct WbufSummaryData {
    magic: u32,
    flags: u32,
    ndocs: u64,
    sum_dl: u64,
}

#[repr(C)]
struct WbufOpenSlot {
    tag: AtomicU64,
    ndocs: AtomicU64,
    sum_dl: AtomicU64,
}

#[derive(Copy, Clone)]
struct OpenTablePtr {
    base: *mut u8,
    stride: usize,
}

thread_local! {
    static WBUF_OPEN_SHM: Cell<Option<OpenTablePtr>> = const { Cell::new(None) };
}

fn open_table() -> Result<OpenTablePtr, SiftError> {
    if let Some(t) = WBUF_OPEN_SHM.with(Cell::get) {
        return Ok(t);
    }
    let c = pg_op(1, 0, pg_args([]))?;
    let t = OpenTablePtr {
        base: c.p[0].cast::<u8>(),
        stride: c.u[0] as usize,
    };
    WBUF_OPEN_SHM.with(|cell| cell.set(Some(t)));
    Ok(t)
}

#[inline]
fn slot_ref(t: OpenTablePtr, idx: usize) -> &'static WbufOpenSlot {
    // SAFETY: `t.base` points to `WBUF_OPEN_SLOTS` cache-line-aligned slots in DSM.
    unsafe {
        &*(t.base
            .add((idx & (WBUF_OPEN_SLOTS - 1)) * t.stride)
            .cast::<WbufOpenSlot>())
    }
}

/// Initializes a freshly-allocated `WbufOpenTable` in DSM (called from `sift_dsm_join`).
///
/// # Safety
/// `base` must point to `WBUF_OPEN_SLOTS * stride` writable bytes aligned to `stride`.
pub(crate) unsafe fn init_open_table_raw(base: *mut u8, stride: usize) {
    let t = OpenTablePtr { base, stride };
    for i in 0..WBUF_OPEN_SLOTS {
        let s = slot_ref(t, i);
        s.tag.store(0, Ordering::Relaxed);
        s.ndocs.store(0, Ordering::Relaxed);
        s.sum_dl.store(0, Ordering::Relaxed);
    }
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
fn wbuf_open_tag(loc: &CRelFileLocator, seg_gen: u64) -> u64 {
    let k0 = (u64::from(loc.spc_oid) << 32) | u64::from(loc.db_oid);
    let k1 = u64::from(loc.rel_number);
    let h = splitmix64(k0 ^ 0x5742_5546)
        ^ splitmix64(k1.wrapping_mul(0x9E37_79B1))
        ^ splitmix64(seg_gen);
    let even = h & !1u64;
    if even == 0 { 2 } else { even }
}

pub(crate) fn wbuf_open_add(
    loc: &CRelFileLocator,
    seg_gen: u64,
    ndocs: u64,
    sum_dl: u64,
) -> Result<(), SiftError> {
    if seg_gen == 0 || (ndocs == 0 && sum_dl == 0) {
        return Ok(());
    }
    let t = open_table()?;
    let tag = wbuf_open_tag(loc, seg_gen);
    let base = ((tag >> 1) as usize) & (WBUF_OPEN_SLOTS - 1);
    for i in 0..WBUF_OPEN_PROBES {
        let s = slot_ref(t, base + i);
        if s.tag.load(Ordering::Relaxed) == tag {
            s.ndocs.fetch_add(ndocs, Ordering::Relaxed);
            s.sum_dl.fetch_add(sum_dl, Ordering::Relaxed);
            return Ok(());
        }
    }
    for _attempt in 0..16 {
        for i in 0..WBUF_OPEN_PROBES {
            let s = slot_ref(t, base + i);
            let cur = s.tag.load(Ordering::Relaxed);
            if cur == tag {
                s.ndocs.fetch_add(ndocs, Ordering::Relaxed);
                s.sum_dl.fetch_add(sum_dl, Ordering::Relaxed);
                return Ok(());
            }
            if cur == 0
                && s.tag
                    .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                s.ndocs.store(ndocs, Ordering::Relaxed);
                s.sum_dl.store(sum_dl, Ordering::Relaxed);
                fence(Ordering::Release);
                s.tag.store(tag, Ordering::Release);
                return Ok(());
            }
        }
        let s = slot_ref(t, base);
        let cur = s.tag.load(Ordering::Relaxed);
        if cur == tag {
            s.ndocs.fetch_add(ndocs, Ordering::Relaxed);
            s.sum_dl.fetch_add(sum_dl, Ordering::Relaxed);
            return Ok(());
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
            return Ok(());
        }
        spin_loop();
    }
    Ok(())
}

pub(crate) fn wbuf_open_clear(loc: &CRelFileLocator, seg_gen: u64) -> Result<(), SiftError> {
    if seg_gen == 0 {
        return Ok(());
    }
    let t = open_table()?;
    let tag = wbuf_open_tag(loc, seg_gen);
    let base = ((tag >> 1) as usize) & (WBUF_OPEN_SLOTS - 1);
    for i in 0..WBUF_OPEN_PROBES {
        let s = slot_ref(t, base + i);
        if s.tag
            .compare_exchange(tag, 0, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            return Ok(());
        }
    }
    Ok(())
}

pub(crate) fn wbuf_open_totals(
    loc: &CRelFileLocator,
    seg_gen: u64,
) -> Result<Option<(u64, u64)>, SiftError> {
    if seg_gen == 0 {
        return Ok(None);
    }
    let t = open_table()?;
    let tag = wbuf_open_tag(loc, seg_gen);
    let base = ((tag >> 1) as usize) & (WBUF_OPEN_SLOTS - 1);
    for i in 0..WBUF_OPEN_PROBES {
        let s = slot_ref(t, base + i);
        if s.tag.load(Ordering::Acquire) == tag {
            fence(Ordering::Acquire);
            let nd = s.ndocs.load(Ordering::Relaxed);
            let dl = s.sum_dl.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if s.tag.load(Ordering::Acquire) == tag {
                return Ok(Some((nd, dl)));
            }
        }
    }
    Ok(None)
}

#[inline]
unsafe fn read_summary_from_page(page_data: *const u8, used: usize) -> Option<WbufSummaryData> {
    if used < SIFT_WBUF_SUMMARY_OFF + core::mem::size_of::<WbufSummaryData>() {
        return None;
    }
    // SAFETY: `page_data` has at least `used` readable bytes.
    let sum = unsafe {
        ptr::read_unaligned(
            page_data
                .add(SIFT_WBUF_SUMMARY_OFF)
                .cast::<WbufSummaryData>(),
        )
    };
    (sum.magic == SIFT_WBUF_SUMMARY_MAGIC).then_some(sum)
}

pub(crate) fn wbuf_stamp_summary(
    index: *mut c_void,
    entry: &SiftSegEntry,
) -> Result<(), SiftError> {
    let loc = unsafe { *crate::host_ops::io_ops::r3_host_rel_locator(index) };
    let r1 = pg_op(
        2,
        0,
        pg_args([index])
            .uints([u64::from(entry.header_blk)])
            .ints([i64::from(BUFFER_LOCK_SHARE)]),
    )?;
    let already = if r1.b[0] && r1.u[1] == u64::from(SIFT_PT_WBUFHEADER) && r1.u[2] == entry.seg_gen
    {
        unsafe { read_summary_from_page(r1.p[1].cast(), r1.u[3] as usize) }
    } else {
        None
    };
    let _ = pg_op(2, 1, pg_args([]).ints([r1.i[2]]))?;
    if let Some(ex) = already
        && (ex.flags & SIFT_WBUF_SUMMARY_SEALED) != 0
    {
        return wbuf_open_clear(&loc, entry.seg_gen);
    }
    let (ndocs, sum_dl) = wbuf_walk_totals(index, entry)?;
    let r2 = pg_op(
        2,
        0,
        pg_args([index])
            .uints([u64::from(entry.header_blk)])
            .ints([i64::from(BUFFER_LOCK_EXCLUSIVE)]),
    )?;
    let write_res = (|| -> Result<(), SiftError> {
        if r2.b[0] && r2.u[1] == u64::from(SIFT_PT_WBUFHEADER) && r2.u[2] == entry.seg_gen {
            let used = r2.u[3] as usize;
            let cur = unsafe { read_summary_from_page(r2.p[1].cast(), used) };
            let update = cur.is_some_and(|s| (s.flags & SIFT_WBUF_SUMMARY_SEALED) == 0);
            let append = cur.is_none() && used == SIFT_WBUF_HEADER_SIZE;
            if update || append {
                let sum = WbufSummaryData {
                    magic: SIFT_WBUF_SUMMARY_MAGIC,
                    flags: SIFT_WBUF_SUMMARY_SEALED,
                    ndocs,
                    sum_dl,
                };
                pg_op(
                    2,
                    2,
                    pg_args([index, (&raw const sum).cast_mut().cast()])
                        .ints([r2.i[2]])
                        .flags([append]),
                )?;
            }
        }
        Ok(())
    })();
    let _ = pg_op(2, 1, pg_args([]).ints([r2.i[2]]));
    write_res?;
    wbuf_open_clear(&loc, entry.seg_gen)
}

pub(crate) fn wbuf_summary(
    index: *mut c_void,
    entry: &SiftSegEntry,
) -> Result<(u64, u64, u64), SiftError> {
    let r = pg_op(
        2,
        3,
        pg_args([index]).uints([u64::from(entry.header_blk), entry.seg_gen]),
    )?;
    let npages = r.u[2];
    let have = unsafe { read_summary_from_page(r.p[1].cast(), r.u[3] as usize) };
    let _ = pg_op(2, 1, pg_args([]).ints([r.i[2]]))?;
    if entry.kind == SIFT_SEG_WBUF_OPEN {
        let loc = unsafe { *crate::host_ops::io_ops::r3_host_rel_locator(index) };
        if let Some((ond, odl)) = wbuf_open_totals(&loc, entry.seg_gen)? {
            let (base_d, base_dl) = have.map_or((0, 0), |s| (s.ndocs, s.sum_dl));
            return Ok((base_d + ond, base_dl + odl, npages));
        }
        if let Some(s) = have
            && (s.ndocs > 0 || s.sum_dl > 0)
        {
            return Ok((s.ndocs, s.sum_dl, npages));
        }
    } else if let Some(s) = have
        && ((s.flags & SIFT_WBUF_SUMMARY_SEALED) != 0 || s.ndocs > 0 || s.sum_dl > 0)
    {
        return Ok((s.ndocs, s.sum_dl, npages));
    }
    let (nd, dl) = wbuf_walk_totals(index, entry)?;
    Ok((nd, dl, npages))
}
